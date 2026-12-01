//! The vector unit's loads and stores. Each is compared with a rule for each byte that is written in another
//! way, with all elements and all addresses that are not aligned, also at DMEM's end.

mod common;

use common::*;
use n64_rsp::transfer::{self as t, Memory};
use n64_rsp::vector::Lanes;

/// A memory and registers with different bytes.
fn setup(random: &mut Random) -> (Box<Memory>, [Lanes; 32]) {
    let dmem = Box::new(core::array::from_fn(|_| random.next() as u8));
    (dmem, core::array::from_fn(|_| Lanes(core::array::from_fn(|_| random.next() as u16))))
}

/// All elements with addresses in the middle and at the end of DMEM.
fn all(mut f: impl FnMut(&mut Random, u32, u32)) {
    let mut random = Random::new(7);
    for e in 0..16 {
        for address in (0x120..0x140).chain(0xfe8..0x1010).chain([u32::MAX - 3, u32::MAX]) {
            f(&mut random, address, e);
        }
    }
}

#[test]
fn plain_loads_fill_bytes_up_to_the_registers_end() {
    all(|random, address, e| {
        let (dmem, r) = setup(random);
        let quad = 16 - (address & 15);
        type F = fn(&mut Lanes, &Memory, u32, u32);
        let loads: [(F, u32); 5] = [
            (t::load_bytes::<1>, 1),
            (t::load_bytes::<2>, 2),
            (t::load_bytes::<4>, 4),
            (t::load_bytes::<8>, 8),
            (t::lqv, quad),
        ];
        for (f, count) in loads {
            let mut register = r[0];
            f(&mut register, &dmem, address, e);
            let old = r[0].to_bytes();
            let expected = core::array::from_fn(|n| {
                let n = n as u32;
                if n >= e && n < e + count {
                    dmem[address.wrapping_add(n - e) as usize & 0xfff]
                } else {
                    old[n as usize]
                }
            });
            assert_eq!(register.to_bytes(), expected, "{count} from {address:x}, element {e}");
        }
    });
}

#[test]
fn plain_stores_wrap_around_the_register() {
    all(|random, address, e| {
        let (dmem, r) = setup(random);
        type F = fn(&Lanes, &mut Memory, u32, u32);
        let stores: [(F, u32); 5] = [
            (t::store_bytes::<1>, 1),
            (t::store_bytes::<2>, 2),
            (t::store_bytes::<4>, 4),
            (t::store_bytes::<8>, 8),
            (t::sqv, 16 - (address & 15)),
        ];
        for (f, count) in stores {
            let (mut found, mut expected) = (dmem.clone(), dmem.clone());
            f(&r[0], &mut found, address, e);
            for n in 0..count {
                let byte = r[0].to_bytes()[(e + n) as usize & 15];
                expected[address.wrapping_add(n) as usize & 0xfff] = byte;
            }
            assert!(found == expected, "{count} to {address:x}, element {e}");
        }
    });
}

#[test]
fn lqv_and_lrv_load_any_16_bytes_together_and_sqv_and_srv_store_them() {
    let mut random = Random::new(8);
    for address in 0x40..0x50 {
        let (dmem, r) = setup(&mut random);
        let mut register = r[0];
        t::lqv(&mut register, &dmem, address, 0);
        t::lrv(&mut register, &dmem, address + 16, 0);
        assert_eq!(register.to_bytes(), dmem[address as usize..][..16]);

        let mut memory = dmem.clone();
        t::sqv(&r[1], &mut memory, address, 0);
        t::srv(&r[1], &mut memory, address + 16, 0);
        assert_eq!(memory[address as usize..][..16], r[1].to_bytes());
        assert_eq!(memory[..address as usize], dmem[..address as usize]);
        assert_eq!(memory[address as usize + 16..], dmem[address as usize + 16..]);
    }
}

#[test]
fn packed_loads_and_stores_turn_into_each_other() {
    let mut random = Random::new(9);
    for address in (0x200..0x208).chain(0xff8..0x1000) {
        let (dmem, r) = setup(&mut random);
        // What was loaded can be stored again, without a change.
        let mut register = r[0];
        let mut memory = dmem.clone();
        t::load_packed::<1, 8>(&mut register, &dmem, address, 0);
        t::store_packed::<false>(&register, &mut memory, address, 0);
        t::load_packed::<1, 7>(&mut register, &dmem, address, 0);
        t::store_packed::<true>(&register, &mut memory, address, 0);
        t::load_packed::<2, 7>(&mut register, &dmem, address, 0);
        t::shv(&register, &mut memory, address, 0);
        t::sfv(&register, &mut memory, address & !7, 0);
        let first = address & !7;
        for n in 0..4 {
            // SFV has written every second lane of what LHV has loaded.
            let from = first.wrapping_add(((address & 7) + 2 * n) & 15);
            assert_eq!(memory[(first + 4 * n) as usize & 0xfff], dmem[from as usize & 0xfff]);
        }
        // The elements from 8 on store in the other way.
        let register = Lanes([0x8180; 8]);
        t::store_packed::<false>(&register, &mut memory, 0x400, 4);
        assert_eq!(memory[0x400..0x408], [0x81, 0x81, 0x81, 0x81, 3, 3, 3, 3]);
        t::store_packed::<true>(&register, &mut memory, 0x400, 12);
        assert_eq!(memory[0x400..0x408], [0x81, 0x81, 0x81, 0x81, 3, 3, 3, 3]);
    }
}

#[test]
fn lfv_loads_every_fourth_byte_into_half_of_the_register() {
    let mut random = Random::new(10);
    let (dmem, r) = setup(&mut random);
    for (e, lanes) in [(0, 0..4), (8, 4..8)] {
        let mut register = r[0];
        t::lfv(&mut register, &dmem, 0x300, e);
        for n in 0..8 {
            // Lane 4 starts 8 bytes after lane 0, and the element moves both back.
            let offset = (n as u32 % 4 * 4 + n as u32 / 4 * 8).wrapping_sub(e) & 15;
            let expected = if lanes.contains(&n) {
                u16::from(dmem[0x300 + offset as usize]) << 7
            } else {
                r[0].0[n]
            };
            assert_eq!(register.0[n], expected, "element {e}, lane {n}");
        }
    }
}

#[test]
fn sfv_stores_zeros_for_some_elements() {
    let mut random = Random::new(11);
    let (dmem, r) = setup(&mut random);
    for e in 0..16 {
        let mut memory = dmem.clone();
        t::sfv(&r[0], &mut memory, 0x403, e);
        let found = [0x403, 0x407, 0x40b, 0x40f].map(|at| memory[at]);
        let lane = |n: usize| (r[0].0[n] >> 7) as u8;
        match e {
            0 | 15 => assert_eq!(found, [0, 1, 2, 3].map(lane)),
            8 => assert_eq!(found, [4, 5, 6, 7].map(lane)),
            1 | 4 | 5 | 11 | 12 => {}
            _ => assert_eq!(found, [0; 4], "element {e}"),
        }
    }
}

/// Register `n` of the group gets lane `n - k` from a row's place `n`, and STV stores it to place `n - k`, where `k` is half
/// of the element. So a row is turned by `k` places.
#[test]
fn ltv_and_stv_use_one_lane_of_each_of_eight_registers() {
    let mut random = Random::new(12);
    let (dmem, r) = setup(&mut random);
    let mut registers = r;
    let mut memory = dmem.clone();
    for k in 0..8 {
        t::ltv(&mut registers, 11, &dmem, 0x100 + 16 * k, 2 * k);
    }
    let word = |of: &Memory, row: usize, n: usize| {
        let at = 0x100 + 16 * row + 2 * (n & 7);
        u16::from_be_bytes([of[at], of[at + 1]])
    };
    for n in 0..8 {
        for k in 0..8 {
            assert_eq!(registers[8 + n].0[(n + 8 - k) & 7], word(&dmem, k, n), "{n} {k}");
        }
    }
    assert_eq!(registers[..8], r[..8]);
    assert_eq!(registers[16..], r[16..]);
    for k in 0..8 {
        t::stv(&registers, 13, &mut memory, 0x100 + 16 * k, 2 * k);
    }
    for k in 0..8 {
        for n in 0..8 {
            assert_eq!(word(&memory, k, n), word(&dmem, k, n + k), "{n} {k}");
        }
    }
    assert!(memory[..0x100] == dmem[..0x100] && memory[0x180..] == dmem[0x180..]);
}

#[test]
fn swv_stores_the_whole_register_around_16_bytes() {
    all(|random, address, e| {
        let (dmem, r) = setup(random);
        let mut memory = dmem.clone();
        t::swv(&r[0], &mut memory, address, e);
        for n in 0..16 {
            let at = (address & !7).wrapping_add(((address & 7) + n) & 15) as usize & 0xfff;
            assert_eq!(memory[at], r[0].to_bytes()[(e + n) as usize & 15]);
        }
    });
}

#[test]
fn offsets_count_in_the_size_of_the_access_and_have_a_sign() {
    for (op, size) in [(0, 1), (1, 2), (2, 4), (3, 8), (4, 16), (6, 8), (7, 8), (8, 16)] {
        let program = [
            addiu(1, 0, 0x800),
            ori(2, 0, 0x5a5a),
            move2(4, 2, 1, 0),
            swc2(op, 1, 0, -3, 1),
            BREAK,
        ];
        let (rsp, _) = run(&program);
        let first = rsp.dmem.iter().position(|&byte| byte != 0);
        assert_eq!(first, Some(0x800 - 3 * size), "op {op}");
    }
}

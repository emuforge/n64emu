//! Our own start: what n64emu does in place of a boot code, and how the trials find a boot code that needs IPL2.

use n64_pif::boot::{Choice, ChosenBy, Cic, Region, Trial, Unknown, choose, entry, own_start};

/// A ROM whose header has this entry.
fn rom(entry: u32) -> Vec<u8> {
    let mut rom = vec![0; 0x20_0000];
    rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
    rom[8..12].copy_from_slice(&entry.to_be_bytes());
    rom
}

#[test]
fn each_chip_has_the_entry_that_n64brew_gives_for_it() {
    let rom = rom(0x8012_5C00);
    let sign = |address: u32| address as i32 as u64;
    for (cic, expected) in [
        (Cic::C6101, 0x8012_5C00),
        (Cic::C6102, 0x8012_5C00),
        (Cic::C6105, 0x8012_5C00),
        (Cic::C6103, 0x8002_5C00),
        (Cic::C6106, 0x7FF2_5C00),
        (Cic::C7102, 0x8000_0480),
    ] {
        assert_eq!(entry(cic, &rom), sign(expected), "{cic:?}");
    }
    assert_eq!(entry(Cic::C6102, &[1, 2, 3]), 0);
}

#[test]
fn our_own_start_copies_the_first_megabyte_to_the_entry_and_keeps_the_flags_where_the_6102s_boot_code_does()
 {
    let rom = rom(0x8024_6000);
    let own = own_start(Cic::C6102, Region::Pal, false, &rom, 4 << 20, &Unknown::default());
    assert_eq!(own.entry, 0xFFFF_FFFF_8024_6000);
    assert_eq!((own.copy_from, own.copy_to, own.copy_length), (0x1000, 0x24_6000, 0x10_0000));
    assert_eq!(
        own.words,
        [(0x300, 0), (0x304, 0), (0x308, 0xB000_0000), (0x30C, 0), (0x314, 0), (0x318, 4 << 20)]
    );
    assert_eq!(own.pi_addresses, (0x34_6000, 0x1000_000C));
    assert_eq!(own.rdram.ri, [0x0E, 0x40, 0x14, 0x1E_3634, 0xF, 1]);
    assert_eq!(own.registers[22], 0x3F);
    assert!(own.dmem[0x40..].iter().all(|&byte| byte == 0));
    // After a reset, NTSC, 8 MiB, and a 6105: s6 as the console left it (the seed is gone by the entry), and the RDRAM interface for
    // 8 MiB (the rest is in the next test)
    let own = own_start(Cic::C6105, Region::Ntsc, true, &rom, 8 << 20, &Unknown::default());
    assert_eq!(own.registers[22], 0xFFFF_FFFF_A000_0200);
    assert_eq!(own.rdram.ri[3], 0x7F_3634);
    assert_eq!(own.rdram.ri[5], 5);
}

#[test]
fn a_6105_gets_what_the_console_s_6105_boot_left_taken_from_the_rom_after_a_power_on_and_after_a_reset()
 {
    // Each word of the ROM's first 4 KiB says where it is, so that what is copied can be told apart
    let mut rom = rom(0x8000_0400);
    for at in (0x40..0x1000).step_by(4) {
        rom[at..at + 4].copy_from_slice(&(0x5A00_0000 | at as u32).to_be_bytes());
    }
    rom[0x10..0x14].copy_from_slice(&0x1234_5678_u32.to_be_bytes());
    for reset in [false, true] {
        let own = own_start(Cic::C6105, Region::Ntsc, reset, &rom, 8 << 20, &Unknown::default());
        // The words in the order in which they are written, so the last one counts
        let mut ram = std::collections::BTreeMap::new();
        for &(at, word) in &own.words {
            ram.insert(at, word);
        }
        // The boot code's 554h to 887h at 4h to 337h, with the flags over 300h to 318h
        assert_eq!(
            (ram[&0x4], ram[&0x2FC], ram[&0x31C], ram[&0x334]),
            (0x5A00_0554, 0x5A00_084C, 0x5A00_086C, 0x5A00_0884)
        );
        assert!(!ram.contains_key(&0) && !ram.contains_key(&0x338));
        assert_eq!(
            [0x300, 0x304, 0x308, 0x30C, 0x310, 0x314, 0x318].map(|at| ram[&at]),
            [1, 0, 0xB000_0000, u32::from(reset), 6105, 0, 8 << 20]
        );
        // The size at 3F0h only after a power-on
        assert_eq!(ram.get(&0x3F0).copied(), (!reset).then_some(8 << 20));
        // 24 pairs from 2FB1F0h, FF0h apart: the boot code's 738h to 7F7h
        assert_eq!((ram[&0x2F_B1F0], ram[&0x2F_B1F4]), (0x5A00_0738, 0x5A00_073C));
        assert_eq!((ram[&0x2F_E1C0], ram[&0x2F_E1C4]), (0x5A00_0750, 0x5A00_0754));
        assert_eq!((ram[&0x31_2080], ram[&0x31_2084]), (0x5A00_07F0, 0x5A00_07F4));
        assert!(!ram.contains_key(&0x31_3070));
        assert!(own.dmem.as_chunks::<4>().0.iter().all(|word| *word == [0xA4, 0x00, 0x20, 0x00]));
        // Registers: a3 is the header's word at 10h and t1 the entry; the others are the console's values
        assert_eq!((own.registers[7], own.registers[9]), (0x1234_5678, 0xFFFF_FFFF_8000_0400));
        assert_eq!(
            (own.registers[22], own.registers[29], own.registers[31]),
            (0xFFFF_FFFF_A000_0200, 0xFFFF_FFFF_A400_1FF0, 0xFFFF_FFFF_A400_2000)
        );
    }
}

#[test]
fn a_6105_s_rsp_gets_the_registers_that_its_games_test_after_a_power_on_and_after_a_reset_and_a_6102_s_none()
 {
    let mut rom = rom(0x8000_0400);
    rom[0x40..0x44].copy_from_slice(&0x1111_2222_u32.to_be_bytes());
    rom[0x520..0x524].copy_from_slice(&0x3333_4444_u32.to_be_bytes());
    // 256 rows of eight halfwords, each 100h, 101h, ... 107h: the sums are 256 times that, in 16 bits. The last row has 1 more in its last one
    for (n, half) in rom[0x1000..0x2000].as_chunks_mut::<2>().0.iter_mut().enumerate() {
        *half = (0x100 + n as u16 % 8 + u16::from(n == 0x7FF)).to_be_bytes();
    }
    // What is before and after it does not count
    rom[0xFFE..0x1000].fill(0xFF);
    rom[0x2000..0x2010].fill(0xFF);
    let sums = [0, 0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x701];
    let start =
        |cic, reset| own_start(cic, Region::Ntsc, reset, &rom, 8 << 20, &Unknown::default());
    for reset in [false, true] {
        let own = start(Cic::C6105, reset);
        let scalar: std::collections::BTreeMap<_, _> = own.rsp_scalar.iter().copied().collect();
        assert_eq!(
            scalar.into_iter().collect::<Vec<_>>(),
            [(4, 0x1111_2222), (5, 0x4_E000), (6, 0x3333_4444), (11, 0x3D8)]
        );
        assert_eq!(own.rsp_vector, [(13, sums)]);
        let own = start(Cic::C6102, reset);
        assert!(own.rsp_scalar.is_empty() && own.rsp_vector.is_empty());
    }
    // A ROM that ends within the 4 KiB, in the middle of a halfword: what is missing is 0
    let short =
        own_start(Cic::C6105, Region::Ntsc, false, &rom[..0x1013], 8 << 20, &Unknown::default());
    assert_eq!(short.rsp_vector, [(13, [0x200, 0x201, 0x102, 0x103, 0x104, 0x105, 0x106, 0x107])]);
    // A try takes the place of what is there
    let mut own = start(Cic::C6105, false);
    assert!(own.try_value("rsp_r4", 5) && own.try_value("rsp_v13", 6));
    assert_eq!(own.rsp_scalar.iter().filter(|(n, _)| *n == 4).collect::<Vec<_>>(), [&(4, 5)]);
    assert_eq!(own.rsp_vector, [(13, [6, 0, 0, 0, 0, 0, 0, 0])]);
}

#[test]
fn a_try_changes_only_the_part_that_it_names() {
    let rom = rom(0x8000_0400);
    let own = own_start(Cic::C6102, Region::Ntsc, false, &rom, 8 << 20, &Unknown::default());
    for (name, value) in [
        ("wait", 5),
        ("chip_mode", 6),
        ("ri_error", 7),
        ("r9", 8),
        ("word:3F0", 9),
        ("rsp_r4", 1),
        ("rsp_v13", 2),
    ] {
        let mut tried = own.clone();
        assert!(tried.try_value(name, value), "{name}");
        assert_ne!(tried, own, "{name}");
    }
    // DMEM has only zeros already
    let mut tried = own.clone();
    assert!(tried.try_value("dmem_zero", 0x0040_0010));
    assert!(!tried.try_value("nothing", 1));
    assert!(!tried.try_value("r32", 1));
    assert!(!tried.try_value("rsp_r0", 1));
    assert!(!tried.try_value("rsp_r32", 1));
    assert!(!tried.try_value("rsp_v32", 1));
    assert!(!tried.try_value("dmem_zero", 0x0FFF_0010));
    assert_eq!(tried, own);
}

#[test]
fn when_no_trial_passes_a_boot_code_that_needs_ipl2_is_a_6105s() {
    let needs = |cic| if cic == Cic::C6103 { Trial::NeedsIpl2 } else { Trial::TimeIsUp };
    assert_eq!(choose(None, "g", None, needs), Choice { cic: Cic::C6105, by: ChosenBy::NeedsIpl2 });
    let kept = Choice { cic: Cic::C6105, by: ChosenBy::NeedsIpl2 }.to_keep("g");
    assert_eq!(kept.map(|kept| kept.cic), Some(Cic::C6105));
    // One that passes wins over one that needs IPL2
    let passes = |cic| if cic == Cic::C6106 { Trial::Passed } else { Trial::NeedsIpl2 };
    assert_eq!(choose(None, "g", None, passes), Choice { cic: Cic::C6106, by: ChosenBy::Trial });
    let none = |_| Trial::NeverGoesOn;
    assert_eq!(choose(None, "g", None, none), Choice { cic: Cic::C6102, by: ChosenBy::Nobody });
}

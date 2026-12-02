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
    // After a reset, NTSC, 8 MiB, and a 6105: the reset's flag, the region, the seed, and the size at 3F0h
    let own = own_start(Cic::C6105, Region::Ntsc, true, &rom, 8 << 20, &Unknown::default());
    assert_eq!(
        own.words,
        [(0x300, 1), (0x304, 0), (0x308, 0xB000_0000), (0x30C, 1), (0x314, 0), (0x3F0, 8 << 20)]
    );
    assert_eq!(own.registers[22], 0x91);
    assert_eq!(own.rdram.ri[3], 0x7F_3634);
    assert_eq!(own.rdram.ri[5], 5);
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

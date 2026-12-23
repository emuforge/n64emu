//! Our own start, with our own test ROM: a boot code that needs IPL2, and a game behind it.

use super::*;
use crate::{
    programs::{
        DMEM_RESULTS, GAME_ENTRY, end_boot, file, file_with_game, own_start_game, reads_imem,
    },
    settings::{CIC, OWN_START},
};

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];

fn game() -> Vec<u8> {
    file_with_game(&reads_imem(), &own_start_game())
}

fn options(own_start: usize) -> Options {
    let mut options = Options { game: "a game".into(), ..Options::default() };
    options.settings[OWN_START] = own_start;
    options
}

/// Runs until the boot ends, for at most 60 frames.
fn boots(console: &mut Console) -> bool {
    (0..60).any(|_| {
        console.run_frame(NO_PADS, false).unwrap();
        console.boot_ended()
    })
}

/// A word of DMEM, as the game left it.
fn dmem_word(console: &mut Console, at: u32) -> u32 {
    let snapshot = console.snapshot();
    let dmem = &snapshot.memories.iter().find(|(name, _)| name == "dmem").unwrap().1;
    let at = (at & 0xFFF) as usize;
    u32::from_be_bytes(dmem[at..at + 4].try_into().unwrap())
}

#[test]
fn a_boot_code_that_reads_imem_before_writing_it_is_a_6105s_and_the_game_starts_with_our_own_start()
{
    let mut console = Console::new(&game(), &options(1)).unwrap();
    assert_eq!(console.cic(), (Cic::C6105, ChosenBy::NeedsIpl2));
    assert!(console.own_start());
    assert!(boots(&mut console));
    // The game found the memory's size and the TV type where our start leaves them for a 6105
    assert_eq!(dmem_word(&mut console, DMEM_RESULTS), 8 << 20);
    assert_eq!(dmem_word(&mut console, DMEM_RESULTS + 4), 1);
    assert_eq!(dmem_word(&mut console, DMEM_RESULTS + 8), 8 << 20);
    // And what was found is kept, so that the next start needs no trial
    let mut again = options(1);
    again.battery = Some(console.battery());
    let console = Console::new(&game(), &again).unwrap();
    assert_eq!(console.cic(), (Cic::C6105, ChosenBy::Kept));
    assert!(console.own_start());
}

#[test]
fn with_the_setting_off_such_a_game_runs_its_own_boot_code_and_never_starts() {
    let mut console = Console::new(&game(), &options(0)).unwrap();
    assert_eq!(console.cic(), (Cic::C6105, ChosenBy::NeedsIpl2));
    assert!(!console.own_start());
    assert!(!boots(&mut console));
}

#[test]
fn a_boot_code_that_passes_a_trial_keeps_it_unless_our_start_is_always_wanted() {
    let game = file_with_game(&end_boot(), &own_start_game());
    let console = Console::new(&game, &options(1)).unwrap();
    assert_eq!(console.cic(), (Cic::C6102, ChosenBy::Trial));
    assert!(!console.own_start());
    let mut console = Console::new(&game, &options(2)).unwrap();
    assert!(console.own_start());
    assert!(boots(&mut console));
    assert_eq!(dmem_word(&mut console, DMEM_RESULTS), 8 << 20);
    assert_eq!(dmem_word(&mut console, DMEM_RESULTS + 8), 0);
}

#[test]
fn a_6105_chosen_in_the_settings_starts_with_our_own_start() {
    let mut chosen = options(1);
    chosen.settings[CIC] = 3;
    let console = Console::new(&file(&end_boot()), &chosen).unwrap();
    assert_eq!(console.cic(), (Cic::C6105, ChosenBy::Setting));
    assert!(console.own_start());
}

#[test]
fn our_own_start_leaves_the_megabyte_the_words_the_memory_and_the_rcp_as_found_and_waits() {
    let mut chosen = options(2);
    chosen.settings[crate::settings::MEMORY] = 1;
    chosen.settings[crate::settings::REGION] = 2;
    chosen.own_start_wait = Some(1000);
    let game = game();
    let mut console = Console::new(&game, &chosen).unwrap();
    assert!(console.run_to_entry(10_000));
    let snapshot = console.snapshot();
    let register = |name: &str| snapshot.registers.iter().find(|(n, _)| n == name).unwrap().1;
    let memory = |name: &str| &snapshot.memories.iter().find(|(n, _)| n == name).unwrap().1;
    assert_eq!(register("pc"), u64::from(GAME_ENTRY) | 0xFFFF_FFFF_0000_0000);
    assert_eq!(snapshot.cycle, 1000);
    let rdram = memory("rdram");
    assert_eq!(rdram.len(), 4 << 20);
    assert!(rdram[0x400..0x400 + 0xF_F000] == game[0x1000..]);
    let word = |at: usize| u32::from_be_bytes(rdram[at..at + 4].try_into().unwrap());
    // A 6105, so the memory's size is at 318h and at 3F0h
    assert_eq!(
        [word(0x300), word(0x308), word(0x318), word(0x3F0)],
        [0, 0xB000_0000, 4 << 20, 4 << 20]
    );
    // As a console's 6105 boot left DMEM: A4002000h in every word
    assert!(memory("dmem").as_chunks::<4>().0.iter().all(|word| *word == [0xA4, 0x00, 0x20, 0x00]));
    for (name, value) in [
        ("RI_MODE", 0x0E),
        ("RI_CONFIG", 0x40),
        ("RI_SELECT", 0x14),
        ("RI_REFRESH", 0x1E_3634),
        ("RI_ERROR", 1),
        ("MI_MODE", 0x0F),
        ("PI_DRAM_ADDR", 0x10_0400),
        ("PI_CART_ADDR", 0x1000_000C),
    ] {
        assert_eq!(register(name), value, "{name}");
    }
    let chips = console.rdram_chips();
    assert!(chips.iter().all(|chip| chip.on && chip.readable), "{chips:?}");
}

#[test]
fn our_own_start_gives_the_rsp_its_registers_after_a_power_on_and_after_a_reset() {
    let mut game = game();
    game[0x520..0x524].copy_from_slice(&0x3333_4444_u32.to_be_bytes());
    let first = u32::from_be_bytes(game[0x40..0x44].try_into().unwrap());
    let given = |console: &Console| {
        let rsp = &console.machine.bus.rsp;
        ([4, 5, 6, 11].map(|n| rsp.scalar.r[n]), rsp.vector.r[13].0)
    };
    let sums = std::array::from_fn(|n| {
        game[0x1000..0x2000].as_chunks::<16>().0.iter().fold(0u16, |sum, row| {
            sum.wrapping_add(u16::from_be_bytes([row[n * 2], row[n * 2 + 1]]))
        })
    });
    assert_ne!(sums, [0; 8]);
    let expected = ([first, 0x4_E000, 0x3333_4444, 0x3D8], sums);
    let mut console = Console::new(&game, &options(1)).unwrap();
    assert_eq!(given(&console), expected);
    assert!(boots(&mut console));
    let rsp = &mut console.machine.bus.rsp;
    rsp.scalar.r = [0; 32];
    rsp.vector.r[13].0 = [0; 8];
    console.press_reset(true);
    console.run_frame(NO_PADS, false).unwrap();
    console.press_reset(false);
    assert!((0..120).any(|_| {
        console.run_frame(NO_PADS, false).unwrap();
        given(&console) == expected
    }));
    // Another chip's boot leaves them as they are
    let console =
        Console::new(&file_with_game(&end_boot(), &own_start_game()), &options(2)).unwrap();
    assert_eq!(given(&console), ([0; 4], [0; 8]));
    // And a try reaches it
    let tries = vec![("rsp_r5".into(), 7), ("rsp_v13".into(), 8)];
    let console = Console::new(&game, &Options { own_start_tries: tries, ..options(1) }).unwrap();
    assert_eq!(given(&console).0[1], 7);
    assert_eq!(given(&console).1[0], 8);
}

#[test]
fn after_a_reset_our_own_start_begins_the_game_again() {
    let mut console = Console::new(&game(), &options(1)).unwrap();
    assert!(boots(&mut console));
    console.press_reset(true);
    console.run_frame(NO_PADS, false).unwrap();
    console.press_reset(false);
    // The boot begins again after the NMI, and the game ends it again
    let ended_again = (0..120).any(|_| {
        console.run_frame(NO_PADS, false).unwrap();
        !console.boot_ended()
    }) && boots(&mut console);
    assert!(ended_again);
}

#[test]
fn hot_code_that_was_given_is_given_back_and_bytes_that_are_none_are_ignored() {
    use n64_jit::{HotList, Source};
    // Without a recompiler, the lists only pass through
    let options = Options { rsp_recompiler: false, ..options(1) };
    let mut console = Console::new(&game(), &options).unwrap();
    assert_eq!(n64_jit::HotList::split(&console.hot_code()), Some(Vec::new()));
    let source = Source { space: 0, address: 0x1000, mode: 0, words: [1, 2, 3].into() };
    let lists = vec![
        HotList { front_end: *b"VR43", units: vec![(source.clone(), vec![0x1000])] },
        HotList { front_end: *b"RSP ", units: vec![(source, vec![0x1004, 0x1008])] },
    ];
    let bytes = HotList::join(&lists);
    assert!(console.use_hot_code(&bytes));
    console.run_frame(NO_PADS, false).unwrap();
    assert_eq!(console.hot_code(), bytes);
    // Bytes that are no lists change nothing
    assert!(!console.use_hot_code(b"not a list"));
    assert!(!console.use_hot_code(&bytes[..bytes.len() - 1]));
    assert_eq!(console.hot_code(), bytes);
}

//! **The real RDP in the console,** with our own programs on the real processor. They need a Vulkan device of the CPU type (such as Mesa's
//! llvmpipe), and print a note and pass without one. No test takes another device.
//!
//! The commands' formats are from n64brew's Reality Display Processor/Commands page, and the VI's registers and their usual values from its
//! Video Interface page. `H_TOTAL_LEAP` has `H_TOTAL` in both halves, a choice of ours that makes no line longer.

use super::*;
use crate::{
    Options, Pad,
    joined::{Real, start_with},
    machine::Machine,
    parts::Rdp as _,
    programs::{NOP, ZERO, beq, copy, file, set_up_memory, store},
    settings::{CIC, MEMORY},
};

type Console = Machine<Real<RealRdp>>;

const NO_PADS: [Pad; 4] = [Pad { buttons: 0, x: 0, y: 0 }; 4];

/// Where the picture is drawn, and its size: 32-bit dots.
const IMAGE: u32 = 0x0010_0000;
const WIDTH: u64 = 320;
const HEIGHT: u64 = 240;
const COLOR: u32 = 0x1122_3344;
/// Where the commands are in RDRAM, and in DMEM.
const LIST: u32 = 0x2000;
const IN_DMEM: u32 = 0xC00;

const DPC_START: u32 = 0xA410_0000;
const DPC_END: u32 = 0xA410_0004;
const DPC_STATUS: u32 = 0xA410_000C;
/// MI_INTR, as the RCP sees it, and its bit for the RDP (n64brew, MIPS Interface).
const MI_INTR: u32 = 0x0430_0008;
const DP: u32 = 1 << 5;

/// Whether there is a device that the tests may use. Without one, it says so.
fn cpu_device() -> bool {
    let found = graphics_devices().is_ok_and(|all| all.iter().any(|device| device.cpu));
    if !found {
        eprintln!("note: no Vulkan device of the CPU type, so the real RDP is not tested");
    }
    found
}

/// A console with the real RDP and 4 MiB, which runs this program as its boot code.
fn console(program: &[u32]) -> Console {
    let mut options = Options::default();
    options.settings[CIC] = 1;
    options.settings[MEMORY] = 1;
    let start =
        start_with::<RealRdp>(&file(program), &options).unwrap_or_else(|why| panic!("{why}"));
    Machine::new(start.set)
}

/// FILL mode, a 32-bit colour image at [`IMAGE`], the scissor around it, the colour, a rectangle over all of it, and a full sync if `sync`.
fn commands(sync: bool) -> Vec<u64> {
    let mut words = vec![
        0x2F << 56 | 3 << 52,
        0x3F << 56 | 3 << 51 | (WIDTH - 1) << 32 | u64::from(IMAGE),
        0x2D << 56 | (WIDTH << 2) << 12 | HEIGHT << 2,
        0x37 << 56 | u64::from(COLOR),
        0x36 << 56 | ((WIDTH - 1) << 2) << 44 | ((HEIGHT - 1) << 2) << 32,
    ];
    if sync {
        words.push(0x29 << 56);
    }
    words
}

/// The commands as the processor stores them.
fn halves(words: &[u64]) -> Vec<u32> {
    words.iter().flat_map(|&word| [(word >> 32) as u32, word as u32]).collect()
}

/// Sets up the memory and ends the boot.
fn begin() -> Vec<u32> {
    let mut words = set_up_memory();
    words.extend(store(0xBFC0_07FC, 8));
    words
}

/// Shows the image: 320 by 240 dots of 32 bits, without filters, as NTSC. With `interlaced`, with serration and an odd number of half lines.
fn show(interlaced: bool) -> Vec<u32> {
    let control = 0x3 | 3 << 8 | 3 << 12 | if interlaced { 1 << 6 } else { 0 };
    let registers = [
        control,
        IMAGE,
        WIDTH as u32,
        2,
        0,
        0x03E5_2239,
        if interlaced { 524 } else { 525 },
        3093,
        3093 << 16 | 3093,
        108 << 16 | 748,
        0x025 << 16 | 0x1FF,
        0x00E << 16 | 0x204,
        0x200,
        0x400,
    ];
    registers.iter().zip(0..).flat_map(|(&value, at)| store(0xA440_0000 + at * 4, value)).collect()
}

/// Goes around for ever.
fn wait() -> [u32; 2] {
    [beq(ZERO, ZERO, -1), NOP]
}

/// Draws from RDRAM.
fn from_rdram(sync: bool) -> Vec<u32> {
    let list = commands(sync);
    let mut words = begin();
    words.extend(copy(0xA000_0000 | LIST, &halves(&list)));
    words.extend(store(DPC_START, LIST));
    words.extend(store(DPC_END, LIST + list.len() as u32 * 8));
    words.extend(wait());
    words
}

fn color_image(console: &mut Console) -> Vec<u8> {
    let start = IMAGE as usize;
    console.memory()[start..start + (WIDTH * HEIGHT * 4) as usize].to_vec()
}

fn filled(console: &mut Console) -> bool {
    color_image(console).chunks(4).all(|dot| dot == COLOR.to_be_bytes())
}

fn frames(console: &mut Console, count: usize) {
    for _ in 0..count {
        console.run_frame(NO_PADS, false).unwrap();
    }
}

/// The RDP gets the commands that have started, and does not finish them.
fn hand_over(console: &mut Console) {
    // Hand over directly: reading an unrelated RDRAM address no longer forces a hand-over
    // when the buffered commands' conservative bounds do not overlap it.
    console.bus.rcp.memory.hand_over();
}

#[test]
fn a_name_is_the_device_with_that_name_or_the_only_one_that_has_it_and_without_one_a_cpu_device() {
    let devices = [("Intel(R) Arc(tm) A770", 2), ("llvmpipe (LLVM 19)", CPU), ("Other GPU", 2)];
    assert_eq!(choose(&devices, None), Ok(1));
    assert_eq!(choose(&devices, Some("Other GPU")), Ok(2));
    assert_eq!(choose(&devices, Some("Arc")), Ok(0));
    // Never the first one that is found
    assert!(
        choose(&[("A GPU", 2), ("Another GPU", 2)], Some("GPU"))
            .unwrap_err()
            .contains("more than one")
    );
    assert!(choose(&devices, Some("nothing")).unwrap_err().contains("llvmpipe"));
    assert!(choose(&devices[..1], None).is_err());
    assert!(choose(&[], None).is_err());
}

#[test]
fn a_device_that_is_not_there_is_an_error_of_its_own() {
    let mut options = Options::default();
    options.graphics.device = Some("a device that no machine has".into());
    let started = start_with::<RealRdp>(&file(&wait()), &options);
    assert!(matches!(started, Err(crate::StartError::Graphics(_))));
}

#[test]
fn ninth_bits_are_the_halves_of_the_rdp_s_bytes_with_the_first_byte_highest() {
    if !cpu_device() {
        return;
    }
    let mut console = console(&wait());
    let rdp = &mut console.bus.rcp.memory.rdp;
    // As the stand-in has them at power-on
    assert_eq!((rdp.ninth(0), rdp.ninth(4)), (0xF, 0xF));
    rdp.set_ninth(8, 0b1000);
    rdp.set_ninth(12, 0b0001);
    assert_eq!(rdp.rdram.ninth()[1], 0b1000_0001, "byte 8 is bit 7, and byte 15 bit 0");
    assert_eq!((rdp.ninth(8), rdp.ninth(12), rdp.ninth(0)), (0b1000, 0b0001, 0xF));
    // Past the end, nothing happens
    rdp.set_ninth(4 << 20, 0);
    assert_eq!(rdp.ninth(4 << 20), 0);
}

#[test]
fn commands_from_rdram_draw_and_a_full_sync_raises_the_rdp_s_interrupt() {
    if !cpu_device() {
        return;
    }
    for sync in [false, true] {
        let mut console = console(&from_rdram(sync));
        frames(&mut console, 2);
        assert!(filled(&mut console), "sync {sync}");
        let interrupt = console.bus.rcp.read_register(MI_INTR) & DP;
        assert_eq!(interrupt != 0, sync, "only a full sync raises it");
    }
}

#[test]
fn commands_from_dmem_draw_the_same() {
    if !cpu_device() {
        return;
    }
    let list = commands(true);
    let mut program = begin();
    program.extend(copy(0xA400_0000 | IN_DMEM, &halves(&list)));
    // XBUS: the commands are in DMEM
    program.extend(store(DPC_STATUS, 2));
    program.extend(store(DPC_START, IN_DMEM));
    program.extend(store(DPC_END, IN_DMEM + list.len() as u32 * 8));
    program.extend(wait());
    let mut console = console(&program);
    frames(&mut console, 2);
    assert!(filled(&mut console));
    assert_ne!(console.bus.rcp.read_register(MI_INTR) & DP, 0);
}

#[test]
fn a_state_saved_while_commands_are_pending_has_what_they_drew() {
    if !cpu_device() {
        return;
    }
    let program = from_rdram(true);
    let mut first = console(&program);
    frames(&mut first, 1);
    hand_over(&mut first);
    assert!(!first.bus.rcp.memory.rdp.pending().is_empty());
    let state = first.save_state().unwrap();
    let mut second = console(&program);
    second.load_state(&state).unwrap();
    assert!(filled(&mut second));
    assert_eq!(first.memory(), second.memory());
    frames(&mut first, 1);
    frames(&mut second, 1);
    assert_eq!(first.save_state(), second.save_state());
}

#[test]
fn a_state_loaded_while_commands_are_pending_drops_them() {
    if !cpu_device() {
        return;
    }
    let program = from_rdram(true);
    let mut console_ = console(&program);
    let before = console_.save_state().unwrap();
    frames(&mut console_, 1);
    hand_over(&mut console_);
    assert!(!console_.bus.rcp.memory.rdp.pending().is_empty());
    console_.load_state(&before).unwrap();
    assert!(console_.bus.rcp.memory.rdp.pending().is_empty());
    assert!(color_image(&mut console_).iter().all(|&byte| byte == 0), "nothing of them is left");
    // It goes on as a console that was never ahead
    let mut fresh = console(&program);
    frames(&mut console_, 1);
    frames(&mut fresh, 1);
    assert!(filled(&mut console_));
    assert_eq!(console_.save_state(), fresh.save_state());
}

#[test]
fn the_picture_of_a_field_shows_what_was_drawn() {
    if !cpu_device() {
        return;
    }
    for interlaced in [false, true] {
        let list = commands(true);
        let mut program = begin();
        program.extend(show(interlaced));
        program.extend(copy(0xA000_0000 | LIST, &halves(&list)));
        program.extend(store(DPC_START, LIST));
        program.extend(store(DPC_END, LIST + list.len() as u32 * 8));
        program.extend(wait());
        let mut console = console(&program);
        frames(&mut console, 3);
        let mut rgba = Vec::new();
        let picture = console.picture(&mut rgba).unwrap().expect("the VI shows something");
        let (width, height) = (picture.width as usize, picture.height as usize);
        eprintln!("interlaced {interlaced}: {picture:?}");
        assert!(width > 0 && height > 0 && rgba.len() == width * height * 4);
        let middle = (height / 2 * width + width / 2) * 4;
        let [red, green, blue, _] = COLOR.to_be_bytes();
        assert_eq!(rgba[middle..middle + 3], [red, green, blue], "interlaced {interlaced}");
        assert_eq!(picture.field.is_some(), interlaced);
        // The same again, as it changes nothing
        let mut again = Vec::new();
        assert_eq!(console.picture(&mut again).unwrap(), Some(picture));
        assert_eq!(again, rgba);
        if interlaced {
            frames(&mut console, 1);
            let next = console.picture(&mut again).unwrap().unwrap();
            assert_ne!(next.field, picture.field, "the other field comes next");
        }
    }
}

#[test]
fn commands_are_split_before_a_color_image_and_after_a_full_sync_and_never_inside_one() {
    let (image, sync, fill, rectangle) = (0x3F << 56, 0x29 << 56, 0x36 << 56, 0x24 << 56);
    // The second word of a texture rectangle looks like a color image here, and is none
    let mut left: &[u64] = &[image, fill, rectangle, image, image, fill, sync, fill];
    let mut parts = Vec::new();
    while !left.is_empty() {
        let (now, later) = left.split_at(super::until_next_image(left));
        parts.push(now.len());
        left = later;
    }
    assert_eq!(parts, [4, 3, 1]);
}

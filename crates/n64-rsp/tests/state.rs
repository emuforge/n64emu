//! Savestates.

mod common;

use common::*;
use forge_state::{StateIo, Stateful};
use n64_rsp::{Direction, Rsp};

fn save(rsp: &Rsp) -> Vec<u8> {
    let mut io = StateIo::save();
    rsp.clone().state(&mut io);
    io.into_bytes()
}

/// Loads a state into an RSP that had another program.
fn restore(bytes: Vec<u8>) -> Result<Rsp, String> {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &[addiu(1, 1, 1), mtc0(1, 4), j(0)]);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(50, &mut console);
    let mut io = StateIo::load(bytes);
    rsp.state(&mut io);
    io.failed().map_or(Ok(rsp), |why| Err(why.into()))
}

/// When this fails, what is in a state changed: give its section a new version, and still read
/// the one before.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Rsp::new().state(&mut io);
    assert_eq!(io.shape_hash(), 4455755216818512233, "{}", io.shape());
}

#[test]
fn a_state_from_the_middle_of_a_row_goes_on_the_same_without_asking_for_its_time_again() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    console.time = Some(40);
    load(&mut rsp, &mut console, 0, &[mfc0(1, 6), sw(1, 0x200, 0), addiu(2, 2, 1), j(0), NOP]);
    rsp.write(0, STATUS, 1, &mut console);
    rsp.write(10, DMA_RAM, 0x80, &mut console);
    rsp.write(10, DMA_READ, 0x10 << 20 | 2 << 12 | 0x1f, &mut console);
    rsp.write(12, DMA_ADDRESS, 0x1800, &mut console);
    rsp.write(12, DMA_WRITE, 0x1f, &mut console);
    for at in [49, 50, 51, 130, 169, 170, 171] {
        rsp.run_to(at, &mut console);
        let loaded = restore(save(&rsp)).unwrap();
        assert_eq!(loaded, rsp);
        assert_eq!(loaded.next_event(), rsp.next_event());
        assert!(loaded.next_event().is_none_or(|next| next > at));
        assert!(loaded.fits(at));
        let (mut one, mut other) = ((rsp.clone(), console.clone()), (loaded, console.clone()));
        // Another time now would show if it were asked for again.
        one.1.calls.clear();
        other.1.calls.clear();
        for (rsp, console) in [&mut one, &mut other] {
            console.time = Some(3);
            rsp.run_to(1000, console);
        }
        assert_eq!(one, other);
        let first = one.1.calls.first().map(|(at, call)| (*at, matches!(call, Call::Time(..))));
        // The first thing is always the copy at the running row's end, unless none runs.
        assert_eq!(first, rsp.dma.is_busy().then_some((rsp.dma.due, false)));
    }
}

#[test]
fn a_state_that_cannot_be_is_refused() {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    rsp.write(100, DMA_READ, 0x1f, &mut console);
    assert!(restore(save(&rsp)).is_ok());
    let bad: [fn(&mut Rsp); 9] = [
        |rsp| rsp.clock = u64::MAX,
        |rsp| rsp.dma.due = u64::MAX,
        |rsp| rsp.dma.busy = Direction::None,
        |rsp| rsp.scalar.r[0] = 1,
        |rsp| rsp.scalar.pc = 0x1000,
        |rsp| rsp.scalar.next_pc = 0xffff,
        |rsp| rsp.vector.carry.0[3] = 1,
        |rsp| rsp.dma.current.length = 1,
        |rsp| rsp.dma.pending.ram_address = 1 << 24,
    ];
    for (n, change) in bad.into_iter().enumerate() {
        let mut rsp = rsp.clone();
        change(&mut rsp);
        assert_eq!(
            restore(save(&rsp)).err().as_deref(),
            Some("the RSP cannot be like this"),
            "{n}"
        );
    }
    let mut bytes = save(&rsp);
    bytes.truncate(5000);
    assert!(restore(bytes).is_err());
    assert!(rsp.fits(100) && rsp.fits(103) && !rsp.fits(104) && !rsp.fits(0x1000_0000));
}

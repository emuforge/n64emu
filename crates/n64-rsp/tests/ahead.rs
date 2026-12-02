//! A lead (`run_to_call`) that the console lets make reads of the RDP's registers ahead (`Bus::may_call_ahead`).

mod common;

use common::*;
use n64_rsp::Rsp;

/// A loop that waits for bit 0 of DPC_STATUS, reads DPC_CURRENT, counts, and goes round again.
fn polling() -> Vec<u32> {
    vec![
        mfc0(1, 11),
        immediate(0x0c, 1, 1, 1),
        beq(1, 0, -3),
        NOP,
        mfc0(2, 10),
        addiu(3, 3, 1),
        j(0),
        NOP,
    ]
}

/// The program running from time 1, up to time 20.
fn started() -> (Rsp, Console) {
    let (mut rsp, mut console) = (Rsp::new(), Console::default());
    load(&mut rsp, &mut console, 0, &polling());
    rsp.write(0, STATUS, 1, &mut console);
    rsp.run_to(20, &mut console);
    (rsp, console)
}

#[test]
fn a_lead_stops_before_a_read_of_the_rdp_unless_the_console_lets_it_through() {
    let (mut rsp, mut console) = started();
    assert!(rsp.run_to_call(500, &mut console) < 30);
    let (mut rsp, mut console) = started();
    console.ahead = true;
    assert_eq!(rsp.run_to_call(500, &mut console), 500);
}

#[test]
fn a_lead_across_reads_that_were_let_through_is_run_to_and_a_rewind_takes_it_back() {
    let (mut lead, mut console) = started();
    let (mut plain, mut other) = (lead.clone(), console.clone());
    console.ahead = true;
    lead.mark();
    let reached = lead.run_to_call(500, &mut console);
    // It made the same reads as run_to, at the same times, and is the same.
    let (mut check, mut third) = (plain.clone(), other.clone());
    check.run_to(reached, &mut third);
    assert!(check == lead);
    assert_eq!(console.calls, third.calls);
    assert!(console.calls.iter().filter(|(_, call)| matches!(call, Call::ReadDpc(_))).count() > 20);
    assert!(lead.rewind());
    assert!(lead == plain);
    // And it goes on as if it never led.
    for at in [600, 601, 1500] {
        lead.run_to(at, &mut console);
        plain.run_to(at, &mut other);
        assert!(lead == plain, "at {at}");
    }
}

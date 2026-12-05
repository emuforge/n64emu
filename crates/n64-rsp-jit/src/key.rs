//! **Keys:** where the RSP is, as one `u64`: the program counter and the whole pipeline, packed. A unit is entered by key, and leaves with
//! the key of where it goes on, so that the state's program counter and pipeline are made from it in Rust, and compiled code never writes
//! them. Our own.
//!
//! The pipeline fits, as each of its stages is one step: one instruction of the scalar unit and one of the vector unit at the most. So a
//! stage loads at most one scalar register, and writes at most one vector register from each unit, or eight from LTV ([`decode`]'s sets).
//! A pipeline that is not of that kind (from a state that was made by hand) has no key, and the interpreter runs there.
//!
//! | Bits | What |
//! |---|---|
//! | 0 to 11 | the program counter, with its lowest two bits |
//! | 12 | `single`: the next step can have only one instruction |
//! | 13 + 17 × n, for stage n (0 is the newest) | 1 bit `load`, 5 bits the scalar register that it loads (0 for none), 11 bits its vector registers |
//!
//! The vector registers are `a × 33 + b`, with `a` 0 for none, 1 to 32 for one register, and 33 to 36 for a group of eight (LTV), and `b`
//! 0 for none or 1 to 32 for one more register. All 64 bits are used, and [`NONE`] is no key that [`encode`] gives.
//!
//! [`decode`]: n64_rsp::decode

use n64_rsp::Rsp;
use n64_rsp::pipeline::{Pipeline, Stage};

/// No key: [`encode`] never gives it. A unit leaves with it where its call left the state as it is ([`crate::calls`]).
pub const NONE: u64 = u64::MAX;

/// Where the stages start.
const STAGES: u32 = 13;
/// Bits of a stage.
const STAGE_BITS: u32 = 17;
/// The bits of the program counter.
pub const PC_MASK: u64 = 0xfff;

/// The vector registers of a stage as two numbers, or `None` if they are not of the kind that one step writes. (Bits are counted
/// without `count_ones`, which is slow on hosts without POPCNT.)
#[inline]
fn vector_code(mask: u32) -> Option<u64> {
    if mask == 0 {
        return Some(0);
    }
    let rest = mask & (mask - 1);
    if rest == 0 {
        return Some((u64::from(mask.trailing_zeros()) + 1) * 33);
    }
    if rest & (rest - 1) == 0 {
        let (first, second) = (mask.trailing_zeros(), rest.trailing_zeros());
        return Some((u64::from(first) + 1) * 33 + u64::from(second) + 1);
    }
    // A group of eight, and one more at the most.
    for group in 0..4u32 {
        let all = 0xffu32 << (8 * group);
        if mask & all == all {
            let rest = mask & !all;
            let code = (33 + u64::from(group)) * 33;
            return if rest == 0 {
                Some(code)
            } else if rest & (rest - 1) == 0 {
                Some(code + u64::from(rest.trailing_zeros()) + 1)
            } else {
                None
            };
        }
    }
    None
}

/// The vector registers of a code.
const fn vector_mask(code: u64) -> u32 {
    let (a, b) = (code / 33, code % 33);
    let first = if a >= 33 {
        0xffu32 << (8 * ((a - 33) & 3))
    } else if a == 0 {
        0
    } else {
        1u32 << ((a - 1) & 31)
    };
    first | if b == 0 { 0 } else { 1u32 << ((b - 1) & 31) }
}

/// [`vector_mask`] of each code of 11 bits.
static VECTOR_MASKS: [u32; 2048] = {
    let mut masks = [0; 2048];
    let mut code = 0;
    while code < 2048 {
        masks[code] = vector_mask(code as u64);
        code += 1;
    }
    masks
};

/// The bits of a stage.
#[inline]
fn stage_code(stage: &Stage) -> Option<u64> {
    let w = stage.written;
    // None, or one register that is not 0.
    let written = if w == 0 {
        0
    } else if w & (w - 1) == 0 && w != 1 {
        u64::from(w.trailing_zeros())
    } else {
        return None;
    };
    Some(u64::from(stage.load) | written << 1 | vector_code(stage.vector_written)? << 6)
}

/// The stage of its bits.
#[inline(always)]
fn stage_of(code: u64) -> Stage {
    let written = (code >> 1) & 31;
    Stage {
        load: code & 1 != 0,
        // Register 0 is none.
        written: 1u32 << written & !1,
        vector_written: VECTOR_MASKS[(code >> 6 & 0x7ff) as usize],
    }
}

/// **The key of a place:** a program counter (below 4096) and the pipeline there. `None` if the pipeline is not one that steps make.
#[must_use]
pub fn encode(pc: u16, pipeline: &Pipeline) -> Option<u64> {
    let mut key = u64::from(pc) & PC_MASK | u64::from(pipeline.single) << 12;
    for (n, stage) in pipeline.stages.iter().enumerate() {
        key |= stage_code(stage)? << (STAGES + STAGE_BITS * n as u32);
    }
    Some(key)
}

/// The program counter and pipeline of a key that [`encode`] gave.
#[must_use]
pub fn decode(key: u64) -> (u16, Pipeline) {
    let stage = |n: u32| stage_of(key >> (STAGES + STAGE_BITS * n) & ((1 << STAGE_BITS) - 1));
    let pipeline = Pipeline { single: key >> 12 & 1 != 0, stages: [stage(0), stage(1), stage(2)] };
    ((key & PC_MASK) as u16, pipeline)
}

/// The key of where the RSP is now, if it is a place where a unit can be entered: not in a delay slot, at a multiple of 4, and with a
/// pipeline that has a key.
#[must_use]
pub fn of(rsp: &Rsp) -> Option<u64> {
    let scalar = &rsp.scalar;
    if scalar.delay || scalar.pc & 3 != 0 || scalar.next_pc != (scalar.pc + 4) & 0xfff {
        return None;
    }
    encode(scalar.pc, &rsp.pipeline)
}

/// Puts the RSP where a key says, not in a delay slot.
pub fn place(rsp: &mut Rsp, key: u64) {
    let (pc, pipeline) = decode(key);
    rsp.scalar.pc = pc;
    rsp.scalar.next_pc = (pc + 4) & 0xfff;
    rsp.scalar.delay = false;
    rsp.pipeline = pipeline;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stage_that_one_step_makes_has_a_key_that_gives_it_back() {
        let mut vectors = vec![0u32];
        for a in 0..32 {
            vectors.push(1 << a);
            for b in 0..32 {
                vectors.push(1 << a | 1 << b);
            }
        }
        for group in 0..4 {
            for b in 0..33 {
                vectors.push(0xff << (8 * group) | if b == 0 { 0 } else { 1 << (b - 1) });
            }
        }
        for &vector_written in &vectors {
            for written in (0..32).map(|n| if n == 0 { 0 } else { 1u32 << n }) {
                for load in [false, true] {
                    let stage = Stage { load, written, vector_written };
                    let pipeline = Pipeline {
                        single: written & 2 != 0,
                        stages: [stage, Stage::default(), stage],
                    };
                    let key = encode(0xffc, &pipeline).expect("a stage of one step");
                    assert_ne!(key, NONE);
                    assert_eq!(decode(key), (0xffc, pipeline));
                }
            }
        }
    }

    #[test]
    fn a_pipeline_that_no_step_makes_has_no_key() {
        let three = Stage { load: false, written: 0, vector_written: 0b111 };
        let two_scalar = Stage { load: true, written: 0b110, vector_written: 0 };
        for stage in [three, two_scalar] {
            let pipeline = Pipeline { single: false, stages: [Stage::default(), stage, stage] };
            assert_eq!(encode(0, &pipeline), None);
        }
    }
}
